/// One place in each cell. Logic can neither drive nor read a carry, so a place below makes the
/// first one and a place above shows the last one. A chain that is too long for the device
/// continues in another one.
module \$carry_chain #(
	parameter WIDTH = 1, CELLS = 1, TAKES_CARRY = 1, SHOWS_CARRY = 1, SHOWS_SUMS = 1
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO
);
	localparam FIRST = TAKES_CARRY ? 1 : 0;
	localparam FITS = WIDTH + FIRST + SHOWS_CARRY <= CELLS;
	localparam PLACES = FITS ? WIDTH : CELLS - FIRST - 1;
	localparam LAST = !FITS || SHOWS_CARRY ? 1 : 0;
	localparam COUNT = FIRST + PLACES + LAST;
	wire [COUNT-1:0] a, b, sums;
	wire [COUNT:0] link;
	assign link[0] = 1'b0;
	genvar place;
	generate
		if (FIRST) assign {a[0], b[0]} = {CI, CI};
		if (LAST) assign {a[COUNT-1], b[COUNT-1]} = 2'b00;
		assign a[FIRST+:PLACES] = A[PLACES-1:0];
		assign b[FIRST+:PLACES] = B[PLACES-1:0];
		assign Y[PLACES-1:0] = sums[FIRST+:PLACES];
		for (place = 0; place < COUNT; place = place + 1) begin : places
			\$adder adder (
				.A(a[place]), .B(b[place]), .CARRY_IN(link[place]),
				.Y(sums[place]), .CARRY_OUT(link[place+1])
			);
		end
		if (FITS) assign CO = SHOWS_CARRY ? sums[COUNT-1] : 1'b0;
		else \$carry_chain #(
			.WIDTH(WIDTH - PLACES), .CELLS(CELLS), .TAKES_CARRY(1), .SHOWS_CARRY(SHOWS_CARRY),
			.SHOWS_SUMS(SHOWS_SUMS)
		) rest (
			.A(A[WIDTH-1:PLACES]), .B(B[WIDTH-1:PLACES]), .CI(sums[COUNT-1]),
			.Y(Y[WIDTH-1:PLACES]), .CO(CO)
		);
	endgenerate
endmodule
