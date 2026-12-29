/// Four places in each CARRY4. A chain that is too long for the device continues in another
/// one, which takes the carry from a net.
module \$carry_chain #(parameter WIDTH = 1, CELLS = 1, TAKES_CARRY = 1, SHOWS_CARRY = 1) (
	input [WIDTH-1:0] A, B,
	input CI,
	output [WIDTH-1:0] Y,
	output CO
);
	localparam COUNT = (WIDTH + 3) / 4;
	wire [COUNT:0] carry, link;
	assign carry[0] = CI;
	assign link[0] = 1'b0;
	assign CO = carry[COUNT];
	genvar at;
	generate
		for (at = 0; at < COUNT; at = at + 1) begin : cells
			localparam LOW = 4 * at;
			localparam PLACES = WIDTH - LOW < 4 ? WIDTH - LOW : 4;
			localparam FIRST = at % CELLS == 0;
			\$adder #(.WIDTH(PLACES), .FIRST(FIRST)) adder (
				.A(A[LOW+:PLACES]), .B(B[LOW+:PLACES]),
				.CARRY(FIRST ? carry[at] : 1'b0), .CARRY_IN(FIRST ? 1'b0 : link[at]),
				.Y({carry[at+1], Y[LOW+:PLACES]}), .CARRY_OUT(link[at+1])
			);
		end
	endgenerate
endmodule
