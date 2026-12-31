/// Four places in each cell. Logic cannot read a carry, so a place above shows the last one.
/// A chain that is too long for the device continues in another one.
module \$carry_chain #(
	parameter WIDTH = 1, CELLS = 1, TAKES_CARRY = 1, SHOWS_CARRY = 1, SHOWS_SUMS = 1
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO
);
	localparam FITS = WIDTH + SHOWS_CARRY <= 4 * CELLS;
	localparam PLACES = FITS ? WIDTH : 4 * CELLS - 1;
	localparam COUNT = FITS ? (WIDTH + SHOWS_CARRY + 3) / 4 : CELLS;
	wire [4*COUNT-1:0] a, b, sums;
	wire [COUNT:0] link;
	assign a = A[PLACES-1:0];
	assign b = B[PLACES-1:0];
	assign Y[PLACES-1:0] = sums[PLACES-1:0];
	assign link[0] = 1'b0;
	genvar at;
	generate
		for (at = 0; at < COUNT; at = at + 1) begin : cells
			\$adder #(.FIRST(at == 0)) adder (
				.A(a[4*at+:4]), .B(b[4*at+:4]),
				.CARRY(at == 0 ? CI : 1'b0), .CARRY_IN(link[at]),
				.Y(sums[4*at+:4]), .CARRY_OUT(link[at+1])
			);
		end
		if (!FITS) \$carry_chain #(
			.WIDTH(WIDTH - PLACES), .CELLS(CELLS), .SHOWS_CARRY(SHOWS_CARRY)
		) rest (
			.A(A[WIDTH-1:PLACES]), .B(B[WIDTH-1:PLACES]), .CI(sums[PLACES]),
			.Y(Y[WIDTH-1:PLACES]), .CO(CO)
		);
		else assign CO = SHOWS_CARRY ? sums[PLACES] : 1'b0;
	endgenerate
endmodule
