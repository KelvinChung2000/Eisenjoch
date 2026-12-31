/// Four places in each CARRY4. The sum and the carry of a place cannot both leave the slice, so
/// a place above shows the carry if somebody reads the sums. A chain that is too long for the
/// device continues in another one, which takes the carry from a net.
module \$carry_chain #(
	parameter WIDTH = 1, CELLS = 1, TAKES_CARRY = 1, SHOWS_CARRY = 1, SHOWS_SUMS = 1
) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO
);
	localparam LAST = SHOWS_CARRY && SHOWS_SUMS ? 1 : 0;
	localparam FITS = WIDTH + LAST <= 4 * CELLS;
	localparam PLACES = FITS ? WIDTH : 4 * CELLS - 1;
	localparam SHOWN = PLACES + (FITS ? LAST : 1);
	localparam COUNT = (SHOWN + 3) / 4;
	wire [SHOWN-1:0] a = A[PLACES-1:0], b = B[PLACES-1:0], sums;
	wire [COUNT:0] carry, link;
	wire shown;
	assign link[0] = 1'b0;
	assign shown = SHOWN > PLACES ? sums[SHOWN-1] : carry[COUNT];
	assign Y[PLACES-1:0] = sums[PLACES-1:0];
	genvar at;
	generate
		for (at = 0; at < COUNT; at = at + 1) begin : cells
			localparam LOW = 4 * at;
			localparam USED = SHOWN - LOW < 4 ? SHOWN - LOW : 4;
			\$adder #(.WIDTH(USED), .FIRST(at == 0)) adder (
				.A(a[LOW+:USED]), .B(b[LOW+:USED]),
				.CARRY(at == 0 ? CI : 1'b0), .CARRY_IN(link[at]),
				.Y({carry[at+1], sums[LOW+:USED]}), .CARRY_OUT(link[at+1])
			);
		end
		if (FITS) assign CO = shown;
		else \$carry_chain #(
			.WIDTH(WIDTH - PLACES), .CELLS(CELLS), .TAKES_CARRY(1), .SHOWS_CARRY(SHOWS_CARRY),
			.SHOWS_SUMS(SHOWS_SUMS)
		) rest (
			.A(A[WIDTH-1:PLACES]), .B(B[WIDTH-1:PLACES]), .CI(shown),
			.Y(Y[WIDTH-1:PLACES]), .CO(CO)
		);
	endgenerate
endmodule
